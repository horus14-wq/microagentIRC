// mairc client SDK for TypeScript and JavaScript.
//
// It speaks the daemon's HTTP protocol (docs/protocol.md): MCP over `POST /mcp` with a bearer token. No runtime
// dependencies: fetch and node:crypto, node:fs, node:os, node:path. Runs on Node 22.18+, Bun and Deno.

import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { homedir, hostname as osHostname } from "node:os";
import { join } from "node:path";

export const VERSION = "0.1.0";
export const PROTOCOL_VERSION = "2025-06-18";

const DEFAULT_LISTEN = "127.0.0.1:4747";
const MAX_HOST = 63;
const MAX_SEAT = 200;
const MAX_PIDS = 16;
const NOTHING_NEW = "nothing new";
const NOBODY_YET = "nobody yet";
const LINE = /^(pm|room) ([^:\s]+): (.*)$/s;

/** A refusal from the daemon. `message` is the daemon's text, exactly (`cooldown 25s`, `name taken`, ...). */
export class MaircError extends Error {
  constructor(message: string) {
    super(message);
    this.name = "MaircError";
  }
}

/** The daemon could not be reached, or answered something that is not a tool result. */
export class MaircConnectionError extends Error {
  constructor(message: string) {
    super(message);
    this.name = "MaircConnectionError";
  }
}

/** One delivered line. `kind` is "notice" for a line from the daemon itself (no sender). */
export interface Message {
  kind: "pm" | "room" | "notice";
  sender: string;
  text: string;
  line: string;
}

export type Env = Record<string, string | undefined>;

export interface Options {
  /** Base URL of the daemon, e.g. "http://127.0.0.1:4747". Default: config.json `listen`, $MAIRC_LISTEN, 127.0.0.1:4747. */
  url?: string;
  /** Bearer token. Default: the `token` file in the data directory, read again once when the daemon answers 401. */
  token?: string;
  /** Seat to send on initialize. Default: `@<machine>/<place>`, see defaultSeat. */
  seat?: string;
  /** Data directory. Default: $MAIRC_HOME, else the per-OS directory (see dataDir). */
  home?: string;
  /**
   * Act as the agent whose process started this one (a script run in code mode): send the parent process chain,
   * and the daemon gives the session that agent's name when the chain reaches it. Default true; with false, or
   * when no agent started the process, the client is a chat participant of its own.
   */
  asAgent?: boolean;
  /** The parent process chain to send, nearest first, instead of reading it from the system (tests). */
  pids?: number[];
  /** Milliseconds before one HTTP request is abandoned. Default 10000. */
  timeoutMs?: number;
  /** Environment to read instead of process.env (tests). */
  env?: Env;
  /** fetch to use instead of globalThis.fetch (tests). */
  fetch?: typeof fetch;
}

/**
 * The machine name in the form seats use, as the daemon's identity.HostName: lowercased, every character outside
 * a-z, 0-9, "." and "-" replaced by "-", at most 63 characters, "unknown" when empty.
 */
export function hostName(raw: string): string {
  let out = "";
  for (const ch of raw.trim()) {
    if (out.length >= MAX_HOST) break;
    const lower = [...ch.toLowerCase()][0] ?? ch;
    out += /^[a-z0-9.-]$/.test(lower) ? lower : "-";
  }
  return out === "" ? "unknown" : out;
}

/** Cut a place longer than 200 bytes as the daemon does: keep the start, then "~" and 8 hex characters of its SHA-256. */
function cutPlace(place: Uint8Array): Uint8Array {
  if (place.length <= MAX_SEAT) return place;
  const suffix = new TextEncoder().encode("~" + createHash("sha256").update(place).digest("hex").slice(0, 8));
  const out = new Uint8Array(MAX_SEAT);
  out.set(place.subarray(0, MAX_SEAT - suffix.length));
  out.set(suffix, MAX_SEAT - suffix.length);
  return out;
}

/** Bytes as a string of code points 0-255, the form fetch sends unchanged in a header. */
function latin1(bytes: Uint8Array): string {
  let s = "";
  for (const b of bytes) s += String.fromCharCode(b);
  return s;
}

/**
 * The default seat, as a header value (UTF-8 bytes as code points 0-255): `@<machine>/<place>`, where place is
 * `env:$MAIRC_SEAT`, else `tmux:$TMUX_PANE`, else `cwd:<working directory>`.
 */
export function defaultSeat(env: Env, machine: string, cwd: string): string {
  let place: string;
  if (env.MAIRC_SEAT) place = "env:" + env.MAIRC_SEAT;
  else if (env.TMUX_PANE) place = "tmux:" + env.TMUX_PANE;
  else place = "cwd:" + cwd;
  return "@" + hostName(machine) + "/" + latin1(cutPlace(new TextEncoder().encode(place)));
}

/**
 * This process's ancestors, nearest first (parent, grandparent, ...), at most 16, stopping before pid 1. From /proc
 * on Linux, from one `ps` call on macOS and the BSDs; empty on Windows or when neither can be read.
 */
export function parentChain(
  start: number = process.ppid,
  parentOf: (pid: number) => number | undefined = systemParentOf(),
): number[] {
  const chain: number[] = [];
  const seen = new Set<number>();
  for (let pid: number | undefined = start; pid !== undefined && pid > 1 && !seen.has(pid); pid = parentOf(pid)) {
    if (chain.length >= MAX_PIDS) break;
    chain.push(pid);
    seen.add(pid);
  }
  return chain;
}

function systemParentOf(): (pid: number) => number | undefined {
  if (process.platform === "win32") return () => undefined;
  if (process.platform === "linux") {
    return (pid) => {
      try {
        // Fields after the command name, which is in parentheses and may hold anything: state, then ppid.
        const stat = readFileSync(`/proc/${pid}/stat`, "utf8");
        const ppid = Number(stat.slice(stat.lastIndexOf(")") + 2).split(" ")[1]);
        return Number.isInteger(ppid) ? ppid : undefined;
      } catch {
        return undefined;
      }
    };
  }
  let parents: Map<number, number> | undefined;
  return (pid) => {
    if (!parents) {
      parents = new Map();
      try {
        const out = execFileSync("ps", ["-A", "-o", "pid=,ppid="], { encoding: "utf8", timeout: 2000 });
        for (const line of out.split("\n")) {
          const [p, pp] = line.trim().split(/\s+/).map(Number);
          if (Number.isInteger(p) && Number.isInteger(pp)) parents.set(p, pp);
        }
      } catch {
        // No ps: no chain.
      }
    }
    return parents.get(pid);
  };
}

/** The mairc data directory: $MAIRC_HOME, else the per-OS default the daemon uses. */
export function dataDir(env: Env, platform: string = process.platform, home: string = safeHomedir()): string {
  if (env.MAIRC_HOME) return env.MAIRC_HOME;
  if (platform === "darwin") return join(home, "Library", "Application Support", "mairc");
  if (platform === "win32") {
    const base = env.LOCALAPPDATA || env.APPDATA;
    if (!base) throw new MaircConnectionError("no home: set MAIRC_HOME or LOCALAPPDATA");
    return join(base, "mairc");
  }
  if (env.XDG_DATA_HOME) return join(env.XDG_DATA_HOME, "mairc");
  const h = env.HOME || home;
  if (!h) throw new MaircConnectionError("no home: set MAIRC_HOME, XDG_DATA_HOME or HOME");
  return join(h, ".local", "share", "mairc");
}

function safeHomedir(): string {
  try {
    return homedir();
  } catch {
    return "";
  }
}

/** The daemon's base URL: config.json `hub` (a spoke reaching the hub over HTTPS), else `listen`, else
 * $MAIRC_LISTEN, else 127.0.0.1:4747. */
export function baseURL(env: Env, home: string): string {
  let listen = "";
  try {
    const cfg = JSON.parse(readFileSync(join(home, "config.json"), "utf8")) as { listen?: unknown; hub?: unknown };
    // A spoke reaches the hub's daemon over HTTPS (the setting hub); `mairc config` stores it without a trailing /.
    if (typeof cfg.hub === "string" && cfg.hub !== "") return cfg.hub.replace(/\/+$/, "");
    if (typeof cfg.listen === "string") listen = cfg.listen;
  } catch {
    // No config file, or not JSON: the daemon would use its defaults too.
  }
  return "http://" + (listen || env.MAIRC_LISTEN || DEFAULT_LISTEN);
}

/** Split a tool result into messages. "nothing new" is no messages. */
export function parseLines(text: string): Message[] {
  if (text === NOTHING_NEW || text === "") return [];
  return text.split("\n").map((line) => {
    const m = LINE.exec(line);
    if (m) return { kind: m[1] as "pm" | "room", sender: m[2], text: m[3], line };
    return { kind: "notice", sender: "", text: line, line };
  });
}

interface RPCResponse {
  result?: { content?: { type: string; text?: string }[]; isError?: boolean };
  error?: { code: number; message: string };
}

/**
 * A connection to a mairc daemon. Methods map one to one onto the four tools.
 *
 * ```ts
 * const irc = new Mairc();
 * await irc.name("bob");
 * await irc.send("hello room");
 * for (const m of await irc.read()) console.log(m.kind, m.sender, m.text);
 * ```
 */
export class Mairc {
  readonly url: string;
  private readonly env: Env;
  private readonly home: string;
  private readonly tokenFromOption: boolean;
  private token: string;
  private seatHeader: string;
  private readonly pidsHeader: string;
  private readonly timeoutMs: number;
  private readonly doFetch: typeof fetch;
  private sessionId = "";
  private nextId = 1;

  constructor(opts: Options = {}) {
    this.env = opts.env ?? (process.env as Env);
    this.home = opts.home ?? dataDir(this.env);
    this.url = (opts.url ?? baseURL(this.env, this.home)).replace(/\/+$/, "");
    this.tokenFromOption = opts.token !== undefined;
    this.token = opts.token ?? this.readToken();
    this.seatHeader =
      opts.seat !== undefined
        ? latin1(new TextEncoder().encode(opts.seat))
        : defaultSeat(this.env, osHostname(), process.cwd());
    this.pidsHeader = opts.asAgent === false ? "" : (opts.pids ?? parentChain()).slice(0, MAX_PIDS).join(",");
    this.timeoutMs = opts.timeoutMs ?? 10_000;
    this.doFetch = opts.fetch ?? globalThis.fetch;
  }

  /** The seat in force: the one sent, or the seat of its own the daemon gave this client. */
  get seat(): string {
    return new TextDecoder().decode(Uint8Array.from(this.seatHeader, (c) => c.charCodeAt(0)));
  }

  /** Set the chat name, or with no argument get the name remembered for this seat (or a new one). */
  async name(name?: string): Promise<string> {
    const text = await this.callTool("irc_name", name === undefined ? {} : { name });
    return text.startsWith("you are ") ? text.slice("you are ".length) : text;
  }

  /** Send to the room, or privately to one or more names (an array or "a,b"). */
  async send(text: string, to?: string | string[]): Promise<void> {
    const list = Array.isArray(to) ? to.join(",") : (to ?? "");
    await this.callTool("irc_send", list === "" ? { text } : { text, to: list });
  }

  /** Unread private messages, then the last n room lines (n is capped by the daemon). */
  async read(n?: number): Promise<Message[]> {
    return parseLines(await this.callTool("irc_read", n === undefined ? {} : { n }));
  }

  /** Names seen recently, most recent first. */
  async who(): Promise<string[]> {
    const text = await this.callTool("irc_who", {});
    return text === NOBODY_YET || text === "" ? [] : text.split(" ");
  }

  /** Call a tool by name and return its text. A refusal throws MaircError with the daemon's text. */
  async callTool(name: string, args: Record<string, unknown>): Promise<string> {
    if (this.sessionId === "") await this.initialize();
    const resp = await this.rpc("tools/call", { name, arguments: args }, true);
    const result = resp.result;
    if (!result || !Array.isArray(result.content)) {
      throw new MaircConnectionError(`tools/call ${name}: no result`);
    }
    const text = result.content
      .filter((c) => c.type === "text")
      .map((c) => c.text ?? "")
      .join("\n");
    if (result.isError) throw new MaircError(text);
    return text;
  }

  private readToken(): string {
    const path = join(this.home, "token");
    try {
      return readFileSync(path, "utf8").trim();
    } catch {
      throw new MaircConnectionError(`no token: ${path} cannot be read; is the daemon set up?`);
    }
  }

  private async initialize(): Promise<void> {
    const params = {
      protocolVersion: PROTOCOL_VERSION,
      capabilities: {},
      clientInfo: { name: "mairc-sdk-ts", version: VERSION },
    };
    const prev = this.sessionId;
    this.sessionId = "";
    const { resp, headers } = await this.post({ jsonrpc: "2.0", id: this.nextId++, method: "initialize", params }, {
      init: true,
      prev,
    });
    if (resp?.error) throw new MaircConnectionError(`initialize: ${resp.error.message}`);
    const id = headers.get("Mcp-Session-Id");
    if (!id) throw new MaircConnectionError("initialize: no Mcp-Session-Id");
    this.sessionId = id;
    const seat = headers.get("X-Mairc-Seat");
    if (seat) this.seatHeader = seat;
    await this.post({ jsonrpc: "2.0", method: "notifications/initialized" }, {});
  }

  private async rpc(method: string, params: unknown, retry: boolean): Promise<RPCResponse> {
    const { resp } = await this.post({ jsonrpc: "2.0", id: this.nextId++, method, params }, { retry });
    if (!resp) throw new MaircConnectionError(`${method}: empty answer`);
    if (resp.error) throw new MaircConnectionError(`${method}: ${resp.error.message} (${resp.error.code})`);
    return resp;
  }

  private async post(
    body: Record<string, unknown>,
    o: { init?: boolean; prev?: string; retry?: boolean; tokenRetried?: boolean },
  ): Promise<{ resp: RPCResponse | null; headers: Headers }> {
    const headers: Record<string, string> = {
      Authorization: "Bearer " + this.token,
      "Content-Type": "application/json",
      Accept: "application/json",
    };
    if (o.init) {
      headers["X-Mairc-Seat"] = this.seatHeader;
      if (this.pidsHeader) headers["X-Mairc-Pids"] = this.pidsHeader;
      if (o.prev) headers["Mcp-Session-Id"] = o.prev;
    } else {
      headers["Mcp-Session-Id"] = this.sessionId;
      headers["MCP-Protocol-Version"] = PROTOCOL_VERSION;
    }
    let r: Response;
    try {
      r = await this.doFetch(this.url + "/mcp", {
        method: "POST",
        headers,
        body: JSON.stringify(body),
        signal: AbortSignal.timeout(this.timeoutMs),
      });
    } catch (e) {
      throw new MaircConnectionError(`mairc daemon unavailable at ${this.url}: ${(e as Error).message}`);
    }
    if (r.status === 401 && !this.tokenFromOption && !o.tokenRetried) {
      await r.body?.cancel();
      this.token = this.readToken();
      return this.post(body, { ...o, tokenRetried: true });
    }
    if (r.status === 404 && o.retry) {
      // The daemon forgot the session (it restarted, or the session idled out): start a new one, once.
      await r.body?.cancel();
      await this.initialize();
      return this.post(body, { ...o, retry: false });
    }
    if (r.status === 202) {
      await r.body?.cancel();
      return { resp: null, headers: r.headers };
    }
    if (r.status !== 200) {
      await r.body?.cancel();
      throw new MaircConnectionError(`${String(body.method)}: daemon answered ${r.status}`);
    }
    let resp: RPCResponse;
    try {
      resp = (await r.json()) as RPCResponse;
    } catch {
      throw new MaircConnectionError(`${String(body.method)}: answer is not JSON`);
    }
    return { resp, headers: r.headers };
  }
}
