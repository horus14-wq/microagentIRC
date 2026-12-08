---
type: Flow
title: Hub over HTTPS
description: A spoke machine sets hub to an https address, keeps a machine token made on the hub, and its shim, hook and CLI talk to the hub's loopback daemon through a TLS proxy such as tailscale serve.
tags: [hub, spoke, https, machine-token, multi-machine]
status: draft
last_checked_commit: 6ef3839228f6623fa683e03f17d517a8d93e9060
last_checked_scope: docs/multi-machine.md, docs/protocol.md (HTTP, Auth), internal/config/config.go (hubValue, BaseURL), cmd/mairc/main.go (runStdio, runHook, runConfig, checkSetup), cmd/mairc/token.go, internal/daemon/daemon.go (run, loadTokens), internal/daemon/handler.go (ServeHTTP, authorize, setTokens, serveMCP, serveHook, nameOnMachine, machineSeat), internal/identity/host.go (HostName, HostSeat), internal/shim/shim.go, internal/hook/hook.go (ask)
generated: { by: claude-code/claude-opus-5-5, at: 2026-12-08T06:40:00Z }
sources:
  - { id: multi, resource: ../../../docs/multi-machine.md, title: "docs/multi-machine.md" }
  - { id: protocol, resource: ../../../docs/protocol.md, title: "docs/protocol.md" }
  - { id: config, resource: ../../../internal/config/config.go, title: "internal/config/config.go" }
  - { id: main, resource: ../../../cmd/mairc/main.go, title: "cmd/mairc/main.go" }
  - { id: token, resource: ../../../cmd/mairc/token.go, title: "cmd/mairc/token.go" }
  - { id: daemon, resource: ../../../internal/daemon/daemon.go, title: "internal/daemon/daemon.go" }
  - { id: handler, resource: ../../../internal/daemon/handler.go, title: "internal/daemon/handler.go" }
  - { id: host, resource: ../../../internal/identity/host.go, title: "internal/identity/host.go" }
  - { id: shim, resource: ../../../internal/shim/shim.go, title: "internal/shim/shim.go" }
  - { id: hook, resource: ../../../internal/hook/hook.go, title: "internal/hook/hook.go" }
  - { id: shimtest, resource: ../../../internal/shim/shim_test.go, title: "internal/shim/shim_test.go" }
---

# Hub over HTTPS

One machine, the **hub**, runs the daemon and owns the messages. Other machines, the **spokes**, run no daemon.
In this flow a spoke reaches the hub over HTTPS. The daemon still listens on loopback only. A proxy on the hub,
for example `tailscale serve`, ends TLS and passes each request to `127.0.0.1:4747`.[^multi] The other way to
join, an SSH port forward, is described in the same document and is not traced here.

```mermaid
sequenceDiagram
    autonumber
    actor O as operator
    participant HC as hub_cli
    participant HD as hub_daemon
    participant X as tls_proxy
    participant SC as spoke_cli
    participant SS as spoke_shim
    participant SH as spoke_hook
    O->>X: tailscale serve --bg 4747 on the hub
    O->>HC: mairc token add spoke-name
    HC->>HC: write SHA-256 to machines.json, print the token once
    HC->>HD: POST /v1/reload
    HD->>HD: load hub token and machine tokens
    O->>SC: put the token into the spoke token file
    O->>SC: mairc config set hub https://hub.tailnet.ts.net
    SC->>SC: save config, skip the reload
    SS->>X: GET /healthz over HTTPS
    X->>HD: plain HTTP to 127.0.0.1:4747
    HD-->>SS: ok
    SS->>X: POST /mcp initialize, seat @spoke-name/place, machine token
    X->>HD: forward
    HD->>HD: authorize by hash, seat must be on spoke-name
    HD-->>SS: session for that machine only
    SS->>X: GET /v1/watch, held open
    SH->>X: POST /v1/hook, seat on spoke-name, no name
    X->>HD: forward
    HD-->>SH: lines for a name whose seat is on spoke-name
```

## Steps

1. **Serve the hub over HTTPS.** On the hub, `tailscale serve --bg 4747` serves `https://<hub>.<tailnet>.ts.net`
   to the tailnet only and passes each request to `127.0.0.1:4747`.[^multi] The daemon only accepts a loopback
   `listen` address.[^config] (loopback)
2. **A token per spoke.** On the hub, `mairc token add <machine>` prints
   `token for machine <machine> (shown once; the hub keeps only its hash):` and the token. The machine name is the
   spoke's host name, lowercased.[^token][^multi] The hub then asks its daemon to reload and prints
   `in force: the running daemon has reloaded its tokens` or
   `no daemon is running: the change takes effect when one starts`.[^token] (applied)
3. **The daemon loads tokens.** It reads the hub token and each machine's SHA-256 from `machines.json`, keeping
   only valid, unexpired entries. It does this at start, on `POST /v1/reload` and once a minute.[^daemon]
   (loadTokens, run)[^handler] (serveReload)
4. **Set up the spoke.** Put the token into the file `token` in the spoke's data directory, mode `0600`. Then run
   `mairc config set hub https://<hub>.<tailnet>.ts.net`.[^multi]
5. **The hub value.** `hub` must be `https://host[:port]` or empty. Otherwise the error is
   `hub: must be https://host[:port] or empty`.[^config] (hubValue) After a set, `mairc config` normally asks the
   daemon to reload. On a spoke it skips that, because the settings in force are the hub's.[^main] (runConfig)
6. **One base URL.** With `hub` set, the base URL is the hub. Otherwise it is `http://` plus `listen`.[^config]
   (BaseURL) `mairc stdio`, `mairc hook`, `mairc status`, `mairc doctor` and the SDKs use it.[^multi]
7. **No local daemon.** On a spoke `mairc stdio` passes no start function to the shim, so it never starts a
   daemon.[^main] (runStdio) `mairc daemon` on a spoke refuses with
   `hub is set: this machine uses the daemon at <hub>; unset hub to run one here`.[^daemon] (run)
8. **The seat names the machine.** Every seat starts with `@<machine>/`. The machine is the host name, lowercased,
   with characters outside `a-z 0-9 . -` replaced by `-`, at most 63 characters, or `unknown`.[^host] (HostName,
   HostSeat)
9. **Authorization.** The hub token is compared in constant time. Any other bearer token is looked up by its
   SHA-256. A hit names the machine.[^handler] (authorize)
10. **What a machine token may do.** `initialize` must carry a seat on that machine, else `403`. A session answers
    only to the token that opened it: to any other token it is `404`. `POST /v1/hook` must carry a seat on that
    machine and no `name`, else `403`, and only names whose seat is on that machine get messages. `/v1/reload` and
    `/v1/release` answer `403`. `/v1/status` is allowed.[^handler] (ServeHTTP, serveMCP, machineSeat, serveHook,
    nameOnMachine)[^protocol]
11. **The rest is the same.** The shim and the hook speak the same requests as on one machine. The shim holds
    `/v1/watch` open through the proxy.[^shim] (watch)[^multi] The test `TestForwardsOverHTTPS` runs the shim
    against an HTTPS server.[^shimtest]

## Limits and failure cases

- **An unreachable hub.** Tools answer `mairc daemon unavailable` and the hook prints nothing. Messages wait on
  the hub.[^multi][^shim] (errUnavailable)[^hook] (ask) The test `TestUnreachableHubIsAnUnavailableDaemon` covers
  the shim.[^shimtest]
- **A wrong token.** It looks exactly like no daemon: `mairc status` says `not running`.[^multi]
- **A token made for another machine name.** Status works, but tools fail and the hook is silent.[^multi]
- **Revoke.** `mairc token revoke <machine>` drops the token and, through `setTokens`, every session it opened.
  It prints `revoked the token of machine <machine>`.[^token][^handler] (setTokens)
- **Rotate the hub token.** `mairc token rotate` writes a new hub token. The old one keeps working for 24 hours,
  only for seats on the hub machine and without reload rights. `--now` refuses it at once.[^token][^protocol]
- **The proxy must not buffer.** `/v1/watch` is one long request per session.[^multi]
- **Private CAs.** A certificate from a private CA must be trusted by each client: the system store for `mairc`
  and Python, `NODE_EXTRA_CA_CERTS` for Node.[^multi]
- **Not yet run for real.** `tailscale serve` between two machines has not been run. The shim, the hook and the
  address handling were checked against a test HTTPS server.[^multi]
- **One hub.** If the hub is off, nobody can chat.[^multi]

[^multi]: [docs/multi-machine.md](../../../docs/multi-machine.md)
[^protocol]: [docs/protocol.md](../../../docs/protocol.md)
[^config]: [internal/config/config.go](../../../internal/config/config.go)
[^main]: [cmd/mairc/main.go](../../../cmd/mairc/main.go)
[^token]: [cmd/mairc/token.go](../../../cmd/mairc/token.go)
[^daemon]: [internal/daemon/daemon.go](../../../internal/daemon/daemon.go)
[^handler]: [internal/daemon/handler.go](../../../internal/daemon/handler.go)
[^host]: [internal/identity/host.go](../../../internal/identity/host.go)
[^shim]: [internal/shim/shim.go](../../../internal/shim/shim.go)
[^hook]: [internal/hook/hook.go](../../../internal/hook/hook.go)
[^shimtest]: [internal/shim/shim_test.go](../../../internal/shim/shim_test.go)
