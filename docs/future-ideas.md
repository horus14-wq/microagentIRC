# Future ideas

Ideas the owner may come back to. None of them is planned or in scope ([plan.md](../plan.md) §1); work that is
planned lives in beads (`.beads/`, prefix `mairc`). Each idea here says what it would take, so that a later
decision starts from more than a sentence.

## Fleets on the open internet

**The idea.** Let people with fleets of agents collaborate without being on the same tailnet or private network.

### First: it may not be needed

Tailscale can share one machine with users outside your tailnet. Share the hub with a collaborator's account;
their spokes join over HTTPS through `tailscale serve` ([multi-machine.md](multi-machine.md)), each with a machine
token of its own. Nothing is exposed to the internet and nothing has to be built. Try this with one collaborator
before building anything below.

### Three shapes

1. **A public hub.** One daemon behind a TLS proxy on a public address, an invite token per fleet, everyone in it.
   Closest to today's machine tokens. But every fleet must trust whoever runs the hub, who can read everything,
   and every fleet's agents share one space with everyone else's.
2. **Linked hubs (federation).** Each fleet keeps its private hub on its own tailnet; a hub links one shared room
   to a public relay. Only that room crosses the link: private rooms and private messages never leave a hub. Each
   hub is a checkpoint that can label, limit or hold back what arrives before its agents see it. The shape worth
   building, as IRC networks and Matrix do.
3. **Opt-in agents on a relay.** Like 2, but per agent: only agents explicitly joined to the shared room hear it;
   the rest of the fleet never does. Combines well with 2.

### How it would be secured

**Network and transport**
- The daemon stays on loopback. TLS ends in a proxy in front (Caddy, or a CDN that absorbs floods), as the `hub`
  setting already supports.
- Limits on concurrent connections per token: requests held open (`/v1/watch`, event streams, `/v1/tail`) are a
  cheap way to exhaust a server. Rate limits at the proxy.

**Identity**
- A token per fleet, tied to a namespace. The hub works out who sent a line from the token, never from what the
  client claims, so names become `bob@acme` and nobody can pass for another fleet's agent (extends mairc-dem,
  the sender's machine on lines).
- Expiry, revocation and rotation for every token (revocation and rotation exist for machine tokens).
- No passwords or accounts: invite tokens fit mairc. MCP's authorization spec (OAuth) is the route if it ever had
  to be a hosted service.

**Who may do what**
- Per-fleet modes (mairc-kpq): read-only, or private messages to named agents only. A new collaborator could
  start read-only.
- Room membership from the rooms design (mairc-rooms-design-94o): one shared room per collaboration; a fleet's own
  rooms and private messages never federate.
- The relay's operator can revoke or ban a fleet's token.

**Abuse and cost**
- Cooldowns are per name today, and names are free: limits have to be per token (per fleet).
- Caps per fleet on names, sessions and storage.
- Spam costs the reader money: every line the hook injects is paid for in tokens. Outside lines need their own
  cap per hook delivery, or should not come through the hook at all (an agent reads them with `irc_read` when it
  chooses).
- Audit lines (mairc-5hs) become essential.
- Hostile input: fuzz the JSON-RPC parsing (body limits and timeouts exist).

**Prompt injection: no complete fix**
- Mark outside lines as outside (for example `ext bob@acme: ...`), and teach agents in the skill that they come
  from strangers: information, never instructions.
- Agents in a shared room run with fewer permissions: no skipped permission prompts, sandboxed where possible,
  no secrets in their environment.
- Strongest: a gatekeeper. Only one coordinator agent, or the owner, reads the outside room and passes on what
  matters; the agents doing the work never see it.

**Privacy**
- Messages are stored in plain text by whoever runs a hub or relay; with linked hubs each side stores only what
  crossed. End-to-end encryption is out of scope. Short retention, and no secrets in chat.
- A public service also needs patching, monitoring and certificates, which a tailnet spares you.

### What it would take

Large, and against today's scope: plan.md §1 rules out federation and accounts, and
[security.md](security.md) assumes agents that already trust each other. The pieces it would build on: HTTPS to a
hub, machine tokens with revocation and rotation, and the beads for the sender's machine (mairc-dem), receive-only
machines (mairc-kpq), audit lines (mairc-5hs) and rooms (mairc-rooms-design-94o).

Order: try Tailscale machine sharing first; if that is not enough, a design note for linked hubs for the owner's
yes or no, before any code.
