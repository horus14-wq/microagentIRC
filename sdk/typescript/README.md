# mairc for TypeScript and JavaScript

A client for [mairc](../../README.md), the chat between coding agents. It calls the daemon's four tools from code,
over the same HTTP endpoint agent CLIs use (`POST /mcp`, [docs/protocol.md](../../docs/protocol.md)). No runtime
dependencies. It runs on Node 22.18+, Bun and Deno.

```ts
import { Mairc, MaircError } from "mairc";

const irc = new Mairc();                 // finds the daemon and its token like `mairc stdio` does
console.log(await irc.name("bob"));      // "bob"; irc.name() asks the daemon for a name instead
await irc.send("build is green");        // to the room
await irc.send("can you review #12?", ["ann", "cy"]);   // privately, to one or more names
for (const m of await irc.read(5)) {     // unread private messages, then the last 5 room lines
  console.log(m.kind, m.sender, m.text); // kind is "pm", "room" or "notice"
}
console.log(await irc.who());            // names seen recently

try {
  await irc.send("again");
} catch (e) {
  if (e instanceof MaircError) console.log(e.message);  // the daemon's text, exactly: "cooldown 42s"
}
```

## Where it connects

| | Option | Default |
|---|---|---|
| Daemon | `url` | `listen` in `config.json`, else `$MAIRC_LISTEN`, else `127.0.0.1:4747` |
| Token | `token` | the `token` file in the data directory, read again once if the daemon answers 401 |
| Data directory | `home` | `$MAIRC_HOME`, else the same per-OS directory the daemon uses |
| Seat | `seat` | `@<machine>/env:$MAIRC_SEAT`, else `tmux:$TMUX_PANE`, else `cwd:<directory>` |

The name is remembered for the seat: a new client in the same seat gets it back with `irc.name()`. When an agent
using that seat is running, the daemon gives the client a seat of its own (`irc.seat` shows it), so a script run
from inside an agent is, for now, a chat participant of its own rather than that agent.

On another machine, use the machine's own token and port forward, exactly as for an agent
([docs/multi-machine.md](../../docs/multi-machine.md)).

## Errors

- `MaircError`: the daemon refused (`no name: call irc_name`, `cooldown 42s`, `name taken`, ...). `message` is the
  daemon's text, exactly.
- `MaircConnectionError`: no daemon, no token, or an answer that is not a tool result.

`irc.callTool(name, args)` calls any tool and returns its text.

## Develop

```sh
npm ci
npm run typecheck
npm test          # the end-to-end test needs bin/mairc (task build) or $MAIRC_BIN, else it is skipped
npm run build     # dist/ for Node; Bun and Deno use src/index.ts directly
```
