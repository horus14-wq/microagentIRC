import assert from "node:assert/strict";
import { mkdtempSync, writeFileSync } from "node:fs";
import { createServer, type IncomingMessage, type ServerResponse } from "node:http";
import type { AddressInfo } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { describe, it } from "node:test";
import { inspect } from "node:util";

import {
  baseURL,
  dataDir,
  defaultSeat,
  hostName,
  Mairc,
  MaircConnectionError,
  MaircError,
  MaircEventsUnsupportedError,
  MaircNoticeError,
  MaircReviewError,
  MaircStructuredUnsupportedError,
  type MessageEnvelope,
  NoticeProducer,
  type Review,
  parentChain,
  parseLines,
  parseWho,
} from "../src/index.ts";

interface Seen {
  method: string;
  path?: string;
  headers: IncomingMessage["headers"];
  body: { id?: number; method: string; params?: { name?: string; arguments?: unknown; _meta?: Record<string, unknown> } };
}

type Reply = (seen: Seen, res: ServerResponse) => void;

/** A fake daemon: records every request and answers with `reply`, defaulting to the happy path. */
async function fakeDaemon(reply?: Reply): Promise<{ url: string; seen: Seen[]; close: () => Promise<void> }> {
  const seen: Seen[] = [];
  let sessions = 0;
  const server = createServer((req, res) => {
    let raw = "";
    req.on("data", (c) => (raw += c));
    req.on("end", () => {
      const s: Seen = { method: req.method ?? "", path: req.url, headers: req.headers, body: JSON.parse(raw) };
      seen.push(s);
      if (reply) {
        reply(s, res);
        if (res.writableEnded) return;
      }
      if (s.body.method === "initialize") {
        sessions++;
        res.writeHead(200, { "Content-Type": "application/json", "Mcp-Session-Id": `s${sessions}` });
        res.end(JSON.stringify({ jsonrpc: "2.0", id: s.body.id, result: { protocolVersion: "2025-06-18" } }));
        return;
      }
      if (s.body.id === undefined) {
        res.writeHead(202).end();
        return;
      }
      const text = s.body.params?.name === "irc_name" ? "you are bob" : "sent";
      res.writeHead(200, { "Content-Type": "application/json" });
      res.end(JSON.stringify({ jsonrpc: "2.0", id: s.body.id, result: { content: [{ type: "text", text }] } }));
    });
  });
  await new Promise<void>((r) => server.listen(0, "127.0.0.1", r));
  const { port } = server.address() as AddressInfo;
  return {
    url: `http://127.0.0.1:${port}`,
    seen,
    close: () => new Promise<void>((r) => server.close(() => r())),
  };
}

function toolText(res: ServerResponse, id: number | undefined, text: string, isError = false): void {
  res.writeHead(200, { "Content-Type": "application/json" });
  res.end(JSON.stringify({ jsonrpc: "2.0", id, result: { content: [{ type: "text", text }], ...(isError ? { isError } : {}) } }));
}

const env = { HOME: "/nonexistent" };

describe("Mairc over HTTP", () => {
  it("initializes, notifies, then calls the tool with the session and token", async () => {
    const d = await fakeDaemon();
    try {
      const irc = new Mairc({ url: d.url + "/", token: "t0k", seat: "@pc/env:w", env, pids: [812, 640] });
      assert.equal(await irc.name("bob"), "bob");
      assert.deepEqual(
        d.seen.map((s) => s.body.method),
        ["initialize", "notifications/initialized", "tools/call"],
      );
      const [init, note, call] = d.seen;
      assert.equal(init.headers.authorization, "Bearer t0k");
      assert.equal(init.headers["x-mairc-seat"], "@pc/env:w");
      assert.equal(init.headers["x-mairc-pids"], "812,640");
      assert.equal(call.headers["x-mairc-pids"], undefined);
      assert.equal(init.headers["mcp-session-id"], undefined);
      assert.equal(init.headers.accept, "application/json");
      assert.deepEqual((init.body.params as { clientInfo: unknown }).clientInfo, { name: "mairc-sdk-ts", version: "0.3.0-rc.3" });
      assert.equal((init.body.params as { protocolVersion: unknown }).protocolVersion, "2025-06-18");
      assert.equal(call.headers["mcp-protocol-version"], "2025-06-18");
      assert.equal(note.headers["mcp-session-id"], "s1");
      assert.equal(call.headers["mcp-session-id"], "s1");
      assert.deepEqual(call.body.params, { name: "irc_name", arguments: { name: "bob" } });
    } finally {
      await d.close();
    }
  });

  it("reports an older daemon without falling back to a read", async () => {
    const d = await fakeDaemon((seen, res) => {
      if (seen.body.method === "server/discover") {
        res.writeHead(400, { "Content-Type": "application/json" }).end(JSON.stringify({
          jsonrpc: "2.0", id: seen.body.id, error: { code: -32601, message: "method not found" },
        }));
      }
    });
    try {
      const irc = new Mairc({ url: d.url, token: "t", seat: "s", env, asAgent: false });
      await assert.rejects(irc.pollEvents("mairc.pm"), MaircEventsUnsupportedError);
      assert.deepEqual(d.seen.map((item) => item.body.method), [
        "initialize", "notifications/initialized", "server/discover",
      ]);
      assert.equal(d.seen[2].headers["mcp-method"], "server/discover");
      assert.equal(d.seen[2].headers["mcp-session-id"], "s1");
    } finally {
      await d.close();
    }
  });

  it("checks structured send discovery and never replays a send after session loss", async () => {
    const message: MessageEnvelope = { kind: "handoff", id: "job-3", corr: "queue-3", ref: "notes.md" };
    for (const version of [undefined, true, 1]) {
      const d = await fakeDaemon((seen, res) => {
        if (seen.body.method === "server/discover") {
          res.writeHead(200, { "Content-Type": "application/json" }).end(JSON.stringify({
            jsonrpc: "2.0", id: seen.body.id,
            result: { resultType: "complete", _meta: { "mairc/features": { message: version } } },
          }));
        } else if (seen.body.params?.name === "irc_send") {
          res.writeHead(404).end();
        }
      });
      try {
        const irc = new Mairc({ url: d.url, token: "t", seat: "s", env, asAgent: false });
        await irc.name("bob");
        if (version === 1) {
          await assert.rejects(irc.sendStructured("take this", "ann", message), /answered 404/);
          assert.deepEqual(d.seen.map((item) => item.body.method), [
            "initialize", "notifications/initialized", "tools/call", "server/discover", "tools/call",
          ]);
          const sent = d.seen[4];
          assert.equal(sent.headers["mcp-protocol-version"], "2026-07-28");
          assert.equal(sent.headers["mcp-name"], "irc_send");
          assert.equal(sent.headers["mcp-session-id"], "s1");
          assert.deepEqual(sent.body.params?._meta?.["mairc/message"], { ...message, v: 1 });
        } else {
          await assert.rejects(irc.sendStructured("take this", "ann", message), MaircStructuredUnsupportedError);
          assert.equal(d.seen.length, 4);
        }
      } finally {
        await d.close();
      }
    }
  });

  it("polls one page with modern session headers and rejects a malformed page", async () => {
    const d = await fakeDaemon((seen, res) => {
      let result: Record<string, unknown>;
      if (seen.body.method === "server/discover") {
        result = { capabilities: { extensions: { "io.modelcontextprotocol/events": {} } } };
      } else if (seen.body.method === "events/poll") {
        const params = seen.body.params as { cursor: string };
        result = { events: [], cursor: "7", truncated: params.cursor === "bad-page" ? 1 : true,
          hasMore: false, nextPollMs: 2000 };
      } else {
        return;
      }
      res.writeHead(200, { "Content-Type": "application/json" }).end(JSON.stringify({
        jsonrpc: "2.0", id: seen.body.id, result: { resultType: "complete", ...result },
      }));
    });
    try {
      const irc = new Mairc({ url: d.url, token: "t", seat: "s", env, asAgent: false });
      const page = await irc.pollEvents("mairc.room", {
        cursor: "expired", arguments: { room: "#team" }, maxEvents: 2,
      });
      assert.deepEqual(page, { events: [], cursor: "7", truncated: true, hasMore: false, nextPollMs: 2000 });
      const poll = d.seen[3];
      assert.equal(poll.headers["mcp-method"], "events/poll");
      assert.equal(poll.headers["mcp-name"], "mairc.room");
      assert.equal(poll.headers["mcp-session-id"], "s1");
      assert.equal(poll.headers["mcp-protocol-version"], "2026-07-28");
      assert.deepEqual(poll.body.params, {
        name: "mairc.room", cursor: "expired", maxEvents: 2, arguments: { room: "#team" },
        _meta: {
          "io.modelcontextprotocol/protocolVersion": "2026-07-28",
          "io.modelcontextprotocol/clientInfo": { name: "mairc-sdk-ts", version: "0.3.0-rc.3" },
          "io.modelcontextprotocol/clientCapabilities": { extensions: { "io.modelcontextprotocol/events": {} } },
        },
      });
      await assert.rejects(irc.pollEvents("mairc.room", { cursor: "bad-page" }), /invalid page/);
      assert.equal(d.seen.filter((item) => item.body.method === "server/discover").length, 1);
    } finally {
      await d.close();
    }
  });

  it("does not forward MCP credentials through redirects", async () => {
    let hits = 0;
    const target = createServer((_req, res) => { hits++; res.writeHead(200).end(); });
    await new Promise<void>((resolve) => target.listen(0, "127.0.0.1", resolve));
    const { port } = target.address() as AddressInfo;
    try {
      for (const code of [302, 307]) {
        for (const method of ["initialize", "tools/call", "server/discover"]) {
          const d = await fakeDaemon((seen, res) => {
            if (seen.body.method === method) res.writeHead(code, { Location: `http://127.0.0.1:${port}/mcp` }).end();
          });
          try {
            const irc = new Mairc({ url: d.url, token: "fixture-token", seat: "s", env, asAgent: false });
            await assert.rejects(method === "server/discover" ? irc.pollEvents("mairc.room") : irc.name("bob"),
              MaircConnectionError);
            const redirected = d.seen.at(-1)!;
            assert.equal(redirected.headers.authorization, "Bearer fixture-token");
            if (method !== "initialize") assert.equal(redirected.headers["mcp-session-id"], "s1");
            assert.equal(hits, 0);
          } finally {
            await d.close();
          }
        }
      }
    } finally {
      await new Promise<void>((resolve, reject) => target.close((error) => error ? reject(error) : resolve()));
    }
  });

  it("keeps notice credentials out of redirects and object display", async () => {
    const target = await fakeDaemon((_seen, res) => {
      res.writeHead(200, { "Content-Type": "application/json" }).end('{"items":[],"cursor":0}');
    });
    const d = await fakeDaemon((_seen, res) => {
      res.writeHead(307, { Location: target.url + "/v1/notices" }).end();
    });
    try {
      const client = new Mairc({ url: d.url, token: "fixture-token", seat: "s", env, asAgent: false });
      const inbox = client.noticeInbox("a".repeat(64));
      const producer = new NoticeProducer(d.url, "b".repeat(64));
      const refused = (error: unknown) => error instanceof MaircNoticeError && error.status === 307;
      await assert.rejects(inbox.poll(), refused);
      await assert.rejects(producer.status(), refused);
      assert.deepEqual(target.seen, []);
      assert.equal(d.seen[0].headers.authorization, "Bearer fixture-token");
      assert.equal(d.seen[0].headers["x-mairc-inbox"], "a".repeat(64));
      assert.equal(d.seen[1].headers.authorization, "Notice " + "b".repeat(64));
      assert.equal(d.seen[1].headers["x-mairc-inbox"], undefined);
      assert.equal(d.seen[1].headers["mcp-session-id"], undefined);
      assert.doesNotMatch(inspect(inbox, { showHidden: true }), /a{64}|fixture-token/);
      assert.doesNotMatch(inspect(producer, { showHidden: true }), /b{64}|fixture-token/);
      assert.deepEqual(d.seen[0].body, { action: "poll", cursor: 0 });
      await assert.rejects(inbox.poll(12, { waitMs: 3000 }), refused);
      assert.deepEqual(d.seen[2].body, { action: "poll", cursor: 12, wait_ms: 3000 });
      assert.throws(() => inbox.poll(0, { waitMs: 3001 }), TypeError);
      assert.equal(d.seen.length, 3);
    } finally {
      await d.close();
      await target.close();
    }
  });

  it("resumes an inbox with its key and the live session", async () => {
    const daemon = await fakeDaemon((seen, res) => {
      if ("action" in seen.body && seen.body.action === "resume") {
        if (seen.headers["x-mairc-inbox"] === "a".repeat(64)) {
          res.writeHead(200, { "Content-Type": "application/json" }).end('{"items":[],"cursor":0}');
        } else {
          res.writeHead(404).end();
        }
      }
    });
    try {
      const client = new Mairc({ url: daemon.url, token: "fixture-token", seat: "s", env, asAgent: false });
      const inbox = client.noticeInbox("a".repeat(64));
      await assert.rejects(inbox.resume(), /call name before resuming/);
      assert.equal(daemon.seen.length, 0);
      await client.name("bob");
      assert.deepEqual((await inbox.resume()).items, []);
      const request = daemon.seen[3];
      assert.deepEqual(request.body, { action: "resume" });
      assert.equal(request.headers.authorization, "Bearer fixture-token");
      assert.equal(request.headers["mcp-session-id"], "s1");
      assert.equal(request.headers["x-mairc-inbox"], "a".repeat(64));
      await assert.rejects(client.noticeInbox("b".repeat(64)).resume(),
        (error: unknown) => error instanceof MaircNoticeError && error.status === 404);
      assert.equal(daemon.seen.length, 5);
    } finally {
      await daemon.close();
    }
  });

  it("binds reviews and decodes the typed operations on the private endpoint", async () => {
    const id = "c".repeat(32);
    const item = {
      id, from: "Alice", to: "Bob", text: "Review this change", reply: "",
      state: "pending", revision: 1, created_ms: 10, updated_ms: 10, deadline_ms: 100,
    };
    const daemon = await fakeDaemon((seen, res) => {
      if ("action" in seen.body) {
        const items = seen.body.action === "bind" ? [] : [item];
        res.writeHead(200, { "Content-Type": "application/json" }).end(JSON.stringify({ items }));
      }
    });
    try {
      const client = new Mairc({ url: daemon.url, token: "fixture-token", seat: "s", env, asAgent: false });
      const reviews = client.reviews("a".repeat(64));
      await assert.rejects(reviews.bind(), /call name before binding/);
      await assert.rejects(reviews.cancel(id, 0, "fixture:cancel"), /positive integer/);
      await assert.rejects(reviews.request("Bob", "review\nnow", "fixture:request"), /one printable line/);
      await assert.rejects(reviews.request("Bob", item.text, ""), /operation ID/);
      assert.equal(daemon.seen.length, 0);
      await client.name("bob");
      assert.equal(await reviews.bind(), undefined);
      const expected: Review = {
        id, from: "Alice", to: "Bob", text: item.text, reply: "", state: "pending", revision: 1,
        createdMs: 10, updatedMs: 10, deadlineMs: 100,
      };
      assert.deepEqual(await reviews.request("Bob", item.text, "fixture:request"), expected);
      assert.deepEqual(await reviews.inbox(), [expected]);
      assert.deepEqual(await reviews.status(id), expected);
      assert.deepEqual(await reviews.respond(id, 1, "accepted", "fixture:accept"), expected);
      assert.deepEqual(await reviews.respond(id, 2, "progress", "fixture:progress", "Checking fixtures"), expected);
      assert.deepEqual(await reviews.cancel(id, 3, "fixture:cancel"), expected);
      const calls = daemon.seen.slice(3);
      assert.deepEqual(calls.map((call) => call.body), [
        { action: "bind" },
        { action: "request", to: "Bob", text: item.text, op: "fixture:request", ttl: 3600 },
        { action: "inbox" },
        { action: "status", id },
        { action: "respond", id, revision: 1, state: "accepted", op: "fixture:accept" },
        { action: "respond", id, revision: 2, state: "progress", op: "fixture:progress", text: "Checking fixtures" },
        { action: "cancel", id, revision: 3, op: "fixture:cancel" },
      ]);
      for (const call of calls) {
        assert.equal(call.path, "/v1/reviews");
        assert.equal(call.headers.authorization, "Bearer fixture-token");
        assert.equal(call.headers["x-mairc-review"], reviews.key);
        assert.equal(call.headers["mcp-session-id"], call === calls[0] ? "s1" : undefined);
      }
    } finally {
      await daemon.close();
    }
  });

  it("refuses review redirects and returns conflicts without replaying requests", async () => {
    const target = await fakeDaemon((_seen, res) => {
      res.writeHead(200, { "Content-Type": "application/json" }).end('{"items":[]}');
    });
    const statuses = [307, 409, 200];
    const daemon = await fakeDaemon((_seen, res) => {
      const status = statuses.shift()!;
      if (status === 307) res.writeHead(307, { Location: target.url + "/v1/reviews" }).end();
      if (status === 409) res.writeHead(409).end(JSON.stringify({ key: "a".repeat(64) }));
      if (status === 200) res.writeHead(200).end('{"items":[{"id":"not-a-review"}]}');
    });
    try {
      const reviews = new Mairc({ url: daemon.url, token: "fixture-token", env, asAgent: false }).reviews("a".repeat(64));
      for (const status of [307, 409]) {
        await assert.rejects(reviews.request("Bob", "Review this change", "fixture:request"),
          (error: unknown) => error instanceof MaircReviewError && error.status === status &&
            !error.message.includes(reviews.key));
      }
      await assert.rejects(reviews.inbox(), /reviews: invalid response/);
      assert.doesNotMatch(inspect(reviews, { showHidden: true }), /a{64}|fixture-token/);
      assert.equal(daemon.seen.length, 3);
      assert.equal(target.seen.length, 0);
    } finally {
      await daemon.close();
      await target.close();
    }
  });

  it("reads a large review inbox page with a bounded response", async () => {
    const text = "𐍈".repeat(128);
    const items = Array.from({ length: 100 }, (_, i) => ({
      id: i.toString(16).padStart(32, "0"), from: "Alice", to: "Bob", text, reply: text,
      state: "accepted", revision: 2, created_ms: 10, updated_ms: 12, deadline_ms: 100,
    }));
    const pages = [{ items }, { items: [], padding: "x".repeat(512 * 1024) }];
    const daemon = await fakeDaemon((_seen, res) => {
      res.writeHead(200).end(JSON.stringify(pages.shift()));
    });
    try {
      const reviews = new Mairc({ url: daemon.url, token: "fixture-token", env, asAgent: false }).reviews("a".repeat(64));
      assert.deepEqual((await reviews.inbox()).map((item) => item.text), Array(100).fill(text));
      await assert.rejects(reviews.inbox(), /reviews: invalid response/);
    } finally {
      await daemon.close();
    }
  });

  it("sends no process chain with asAgent false, and its own chain by default", async () => {
    const d = await fakeDaemon();
    try {
      await new Mairc({ url: d.url, token: "t", seat: "s", env, asAgent: false, pids: [5] }).who();
      await new Mairc({ url: d.url, token: "t", seat: "s", env }).who();
      const inits = d.seen.filter((s) => s.body.method === "initialize");
      assert.equal(inits[0].headers["x-mairc-pids"], undefined);
      if (process.platform !== "win32") {
        assert.equal(String(inits[1].headers["x-mairc-pids"]).split(",")[0], String(process.ppid));
      }
    } finally {
      await d.close();
    }
  });

  it("builds the send arguments: room, a list, a comma string", async () => {
    const d = await fakeDaemon();
    try {
      const irc = new Mairc({ url: d.url, token: "t", seat: "s", env });
      await irc.send("hi");
      await irc.send("hi", ["a", "b"]);
      await irc.send("hi", "c,d");
      await irc.send("hi", []);
      const args = d.seen.filter((s) => s.body.method === "tools/call").map((s) => s.body.params?.arguments);
      assert.deepEqual(args, [{ text: "hi" }, { text: "hi", to: "a,b" }, { text: "hi", to: "c,d" }, { text: "hi" }]);
    } finally {
      await d.close();
    }
  });

  it("requires one name before connecting for a private send", async () => {
    const d = await fakeDaemon();
    try {
      const irc = new Mairc({ url: d.url, token: "t", seat: "s", env });
      for (const to of [undefined, null, "", " ", "x", "Ann\n", " Ann", "#all", "ALL", "Irc", "room",
                        "system", "#dev", "Ann,Bob", [], ["Ann"], "a".repeat(25)]) {
        await assert.rejects(irc.sendPrivate({ text: "sensitive", to: to as string }), /one agent name/);
      }
      assert.equal(d.seen.length, 0);
      await irc.sendPrivate({ text: "review", to: "Dana_2" });
      const calls = d.seen.filter((s) => s.body.method === "tools/call").map((s) => s.body.params);
      assert.deepEqual(calls, [{ name: "irc_send", arguments: { text: "review", to: "Dana_2" } }]);
    } finally {
      await d.close();
    }
  });

  it("passes rooms to irc_name and keeps the rooms its answer names; sends to a room", async () => {
    const answers = [
      "you are bob",
      "you are bob in #all #team, doing: parser bead",
      "you are bob",
      "you are bob, doing: x",
      "you are bob in #team",
    ];
    const d = await fakeDaemon((s, res) => {
      if (s.body.method !== "tools/call" || s.body.params?.name !== "irc_name") return;
      toolText(res, s.body.id, answers.shift() ?? "");
    });
    try {
      const irc = new Mairc({ url: d.url, token: "t", seat: "s", env });
      assert.equal(await irc.name("bob"), "bob");
      assert.equal(irc.rooms, undefined);
      assert.equal(await irc.name(undefined, { doing: "parser bead", rooms: "#all,#team" }), "bob");
      assert.deepEqual(irc.rooms, ["#all", "#team"]);
      assert.equal(await irc.name(undefined, { rooms: "" }), "bob");
      assert.deepEqual(irc.rooms, ["#all"]);
      assert.equal(await irc.name(undefined, { doing: "x" }), "bob");
      assert.deepEqual(irc.rooms, ["#all"]);
      assert.equal(await irc.name(undefined, { rooms: ["#team"] }), "bob");
      assert.deepEqual(irc.rooms, ["#team"]);
      await irc.send("hi", "#team", { topic: true });
      const args = d.seen.filter((s) => s.body.method === "tools/call").map((s) => s.body.params?.arguments);
      assert.deepEqual(args, [
        { name: "bob" },
        { doing: "parser bead", rooms: "#all,#team" },
        { rooms: "" },
        { doing: "x" },
        { rooms: "#team" },
        { text: "hi", to: "#team", topic: true },
      ]);
    } finally {
      await d.close();
    }
  });

  it("builds the read arguments: n, skip, both, neither", async () => {
    const d = await fakeDaemon();
    try {
      const irc = new Mairc({ url: d.url, token: "t", seat: "s", env });
      await irc.read();
      await irc.read(5);
      await irc.read(5, { skip: 10 });
      await irc.read(undefined, { skip: 3 });
      await irc.read(2, {});
      const args = d.seen.filter((s) => s.body.method === "tools/call").map((s) => s.body.params?.arguments);
      assert.deepEqual(args, [{}, { n: 5 }, { n: 5, skip: 10 }, { skip: 3 }, { n: 2 }]);
    } finally {
      await d.close();
    }
  });

  it("builds the who arguments and reads names, the +N more count and capitals", async () => {
    const d = await fakeDaemon((s, res) => {
      if (s.body.method !== "tools/call") return;
      const prefix = (s.body.params?.arguments as { prefix?: string }).prefix;
      toolText(res, s.body.id, prefix === undefined ? "Ann (tests, 3m)\nbob\n+12 more" : "Ann");
    });
    try {
      const irc = new Mairc({ url: d.url, token: "t", seat: "s", env });
      assert.deepEqual(await irc.who(), {
        names: ["Ann", "bob"],
        doing: { Ann: { text: "tests", age: "3m" } },
        more: 12,
      });
      assert.deepEqual(await irc.who({ prefix: "a" }), { names: ["Ann"], doing: {}, more: 0 });
      const args = d.seen.filter((s) => s.body.method === "tools/call").map((s) => s.body.params?.arguments);
      assert.deepEqual(args, [{}, { prefix: "a" }]);
    } finally {
      await d.close();
    }
  });

  for (const text of ["cooldown 25s", "cooldown 25s: dave"]) {
    it(`raises MaircError with the daemon's exact text: ${text}`, async () => {
      const d = await fakeDaemon((s, res) => {
        if (s.body.method === "tools/call") toolText(res, s.body.id, text, true);
      });
      try {
        const irc = new Mairc({ url: d.url, token: "t", seat: "s", env });
        await assert.rejects(irc.send("hi", "Dave"), (e: unknown) => e instanceof MaircError && e.message === text);
      } finally {
        await d.close();
      }
    });
  }

  it("initializes again after a 404, sending the old session id, and retries once", async () => {
    let forgot = false;
    const d = await fakeDaemon((s, res) => {
      if (s.body.method === "tools/call" && !forgot) {
        forgot = true;
        res.writeHead(404).end();
      }
    });
    try {
      const irc = new Mairc({ url: d.url, token: "t", seat: "s", env });
      await irc.send("hi");
      const methods = d.seen.map((s) => s.body.method);
      assert.deepEqual(methods, [
        "initialize",
        "notifications/initialized",
        "tools/call",
        "initialize",
        "notifications/initialized",
        "tools/call",
      ]);
      assert.equal(d.seen[3].headers["mcp-session-id"], "s1");
      assert.equal(d.seen[5].headers["mcp-session-id"], "s2");
    } finally {
      await d.close();
    }
  });

  it("reads the token file again after a 401", async () => {
    const home = mkdtempSync(join(tmpdir(), "mairc-sdk-"));
    writeFileSync(join(home, "token"), "old\n");
    const d = await fakeDaemon((s, res) => {
      if (s.headers.authorization !== "Bearer new") res.writeHead(401).end();
    });
    try {
      const irc = new Mairc({ url: d.url, home, seat: "s", env });
      writeFileSync(join(home, "token"), "new\n");
      await irc.send("hi");
      assert.equal(d.seen[0].headers.authorization, "Bearer old");
      assert.equal(d.seen.at(-1)?.headers.authorization, "Bearer new");
    } finally {
      await d.close();
    }
  });

  it("does not retry a 401 when the token was given", async () => {
    const d = await fakeDaemon((_s, res) => res.writeHead(401).end());
    try {
      const irc = new Mairc({ url: d.url, token: "t", seat: "s", env });
      await assert.rejects(irc.send("hi"), (e: unknown) => e instanceof MaircConnectionError && /401/.test(e.message));
      assert.equal(d.seen.length, 1);
    } finally {
      await d.close();
    }
  });

  it("uses the seat of its own the daemon gives", async () => {
    const d = await fakeDaemon((s, res) => {
      if (s.body.method === "initialize") {
        res.writeHead(200, { "Mcp-Session-Id": "x", "X-Mairc-Seat": "@pc/cwd:/w#0011aabb" });
        res.end(JSON.stringify({ jsonrpc: "2.0", id: s.body.id, result: {} }));
      }
    });
    try {
      const irc = new Mairc({ url: d.url, token: "t", seat: "@pc/cwd:/w", env });
      await irc.send("hi");
      assert.equal(irc.seat, "@pc/cwd:/w#0011aabb");
    } finally {
      await d.close();
    }
  });

  it("reports an unreachable daemon as MaircConnectionError", async () => {
    const d = await fakeDaemon();
    await d.close();
    const irc = new Mairc({ url: d.url, token: "t", seat: "s", env });
    await assert.rejects(irc.who(), (e: unknown) => e instanceof MaircConnectionError && /unavailable/.test(e.message));
  });

  it("maps 'nothing new' and 'nobody yet' to empty lists", async () => {
    const d = await fakeDaemon((s, res) => {
      if (s.body.method !== "tools/call") return;
      toolText(res, s.body.id, s.body.params?.name === "irc_read" ? "nothing new" : "nobody yet");
    });
    try {
      const irc = new Mairc({ url: d.url, token: "t", seat: "s", env });
      assert.deepEqual(await irc.read(), []);
      assert.deepEqual(await irc.who(), { names: [], doing: {}, more: 0 });
    } finally {
      await d.close();
    }
  });
});

describe("parseLines", () => {
  const cases: [string, ReturnType<typeof parseLines>][] = [
    ["nothing new", []],
    ["pm bob: hi", [{ kind: "pm", sender: "bob", text: "hi", line: "pm bob: hi" }]],
    ["room ann: a: b", [{ kind: "room", sender: "ann", text: "a: b", line: "room ann: a: b", room: "all" }]],
    ["pm Red-Dog_7: x:y", [{ kind: "pm", sender: "Red-Dog_7", text: "x:y", line: "pm Red-Dog_7: x:y" }]],
    [
      "room: 4 earlier lines skipped\nroom Bob: x",
      [
        {
          kind: "notice",
          about: "room",
          sender: "",
          text: "4 earlier lines skipped",
          line: "room: 4 earlier lines skipped",
          room: "all",
        },
        { kind: "room", sender: "Bob", text: "x", line: "room Bob: x", room: "all" },
      ],
    ],
    // mairc-ai1: a room other than #all is named after the kind, for lines, topics and notices.
    [
      "topic #team ann: parser\nroom #team: 12 earlier lines skipped\nroom #team owl@spoke1: a: b",
      [
        { kind: "topic", sender: "ann", text: "parser", line: "topic #team ann: parser", room: "team" },
        {
          kind: "notice",
          about: "room",
          sender: "",
          text: "12 earlier lines skipped",
          line: "room #team: 12 earlier lines skipped",
          room: "team",
        },
        { kind: "room", sender: "owl", machine: "spoke1", text: "a: b", line: "room #team owl@spoke1: a: b", room: "team" },
      ],
    ],
    [
      "pm: 1 older message dropped\npm ann: hi\npm: 3 more, irc_read",
      [
        { kind: "notice", about: "pm", sender: "", text: "1 older message dropped", line: "pm: 1 older message dropped" },
        { kind: "pm", sender: "ann", text: "hi", line: "pm ann: hi" },
        { kind: "notice", about: "pm", sender: "", text: "3 more, irc_read", line: "pm: 3 more, irc_read" },
      ],
    ],
    ["pm: 2 older messages dropped", [{ kind: "notice", about: "pm", sender: "", text: "2 older messages dropped", line: "pm: 2 older messages dropped" }]],
    ["something else", [{ kind: "notice", sender: "", text: "something else", line: "something else" }]],
    [
      "topic ann: goal: ship rc5\nroom ann: goal: ship rc5",
      [
        { kind: "topic", sender: "ann", text: "goal: ship rc5", line: "topic ann: goal: ship rc5", room: "all" },
        { kind: "room", sender: "ann", text: "goal: ship rc5", line: "room ann: goal: ship rc5", room: "all" },
      ],
    ],
    // A line from another machine names it after the sender (mairc-dem).
    [
      "pm owl@spoke1: hi\ntopic ann@hub-2.lan: goal: x\nroom bob: y",
      [
        { kind: "pm", sender: "owl", machine: "spoke1", text: "hi", line: "pm owl@spoke1: hi" },
        {
          kind: "topic",
          sender: "ann",
          machine: "hub-2.lan",
          text: "goal: x",
          line: "topic ann@hub-2.lan: goal: x",
          room: "all",
        },
        { kind: "room", sender: "bob", text: "y", line: "room bob: y", room: "all" },
      ],
    ],
  ];
  for (const [input, want] of cases) {
    it(JSON.stringify(input), () => assert.deepEqual(parseLines(input), want));
  }
});

describe("parseWho", () => {
  const cases: [string, ReturnType<typeof parseWho>][] = [
    ["nobody yet", { names: [], doing: {}, more: 0 }],
    ["", { names: [], doing: {}, more: 0 }],
    ["ann", { names: ["ann"], doing: {}, more: 0 }],
    ["Bob\nann", { names: ["Bob", "ann"], doing: {}, more: 0 }],
    ["ann\nbob\n+12 more", { names: ["ann", "bob"], doing: {}, more: 12 }],
    ["more\nann", { names: ["more", "ann"], doing: {}, more: 0 }],
    [
      "bob (store migration, 3m)\nann\ncy (reviews, then (maybe) docs, 47h)\n+2 more",
      {
        names: ["bob", "ann", "cy"],
        doing: { bob: { text: "store migration", age: "3m" }, cy: { text: "reviews, then (maybe) docs", age: "47h" } },
        more: 2,
      },
    ],
    [
      "topic ann: goal: ship rc5\nann\n+1 more",
      {
        names: ["ann"],
        doing: {},
        more: 1,
        topic: { kind: "topic", sender: "ann", text: "goal: ship rc5", line: "topic ann: goal: ship rc5", room: "all" },
      },
    ],
    [
      "topic ann: goal\nnobody yet",
      {
        names: [],
        doing: {},
        more: 0,
        topic: { kind: "topic", sender: "ann", text: "goal", line: "topic ann: goal", room: "all" },
      },
    ],
    [
      "topic ann@spoke1: goal\nann",
      {
        names: ["ann"],
        doing: {},
        more: 0,
        topic: { kind: "topic", sender: "ann", machine: "spoke1", text: "goal", line: "topic ann@spoke1: goal", room: "all" },
      },
    ],
    // mairc-ai1: a room's members under its topic; "#" lists the rooms with their member counts.
    [
      "topic #team ann: parser\nann (tests, 3m)",
      {
        names: ["ann"],
        doing: { ann: { text: "tests", age: "3m" } },
        more: 0,
        topic: { kind: "topic", sender: "ann", text: "parser", line: "topic #team ann: parser", room: "team" },
      },
    ],
    ["#all 120\n#team 7\n+2 more", { names: ["#all", "#team"], doing: {}, more: 2,
      roomCounts: { "#all": 120, "#team": 7 } }],
    // An agent named "topic", with or without a status, is a name.
    ["topic (store: x, 3m)\ntopic", { names: ["topic", "topic"], doing: { topic: { text: "store: x", age: "3m" } }, more: 0 }],
  ];
  for (const [input, want] of cases) {
    it(JSON.stringify(input), () => assert.deepEqual(parseWho(input), want));
  }
});

describe("parentChain", () => {
  const tree = new Map([
    [50, 40],
    [40, 30],
    [30, 1],
    [9, 8],
    [8, 9],
  ]);
  const parentOf = (pid: number) => tree.get(pid);
  it("walks to pid 1, which is left out", () => assert.deepEqual(parentChain(50, parentOf), [50, 40, 30]));
  it("stops at an unknown parent", () => assert.deepEqual(parentChain(70, parentOf), [70]));
  it("stops at a loop", () => assert.deepEqual(parentChain(9, parentOf), [9, 8]));
  it("keeps at most 16", () => assert.equal(parentChain(1000, (p) => p - 1).length, 16));
  it("reads this system's chain", () => {
    if (process.platform === "win32") return;
    const chain = parentChain();
    assert.equal(chain[0], process.ppid);
    assert.ok(chain.length >= 1 && chain.length <= 16);
  });
});

describe("hostName", () => {
  const cases: [string, string][] = [
    ["BuildBox", "buildbox"],
    ["  my_host.local ", "my-host.local"],
    ["", "unknown"],
    ["   ", "unknown"],
    ["héllo", "h-llo"],
    ["a".repeat(70), "a".repeat(63)],
  ];
  for (const [raw, want] of cases) it(JSON.stringify(raw), () => assert.equal(hostName(raw), want));
});

describe("defaultSeat", () => {
  it("prefers MAIRC_SEAT, then TMUX_PANE, then the working directory", () => {
    assert.equal(defaultSeat({ MAIRC_SEAT: "w", TMUX_PANE: "%1" }, "PC", "/x"), "@pc/env:w");
    assert.equal(defaultSeat({ TMUX_PANE: "%1" }, "PC", "/x"), "@pc/tmux:%1");
    assert.equal(defaultSeat({}, "PC", "/x"), "@pc/cwd:/x");
  });
  it("cuts a place over 200 bytes like the daemon", () => {
    // identity.Seat keeps 191 bytes, then "~" and the first 8 hex characters of sha256("cwd:/" + 300 "a").
    const seat = defaultSeat({}, "pc", "/" + "a".repeat(300));
    assert.equal(seat.length, "@pc/".length + 200);
    assert.equal(seat, "@pc/cwd:/" + "a".repeat(186) + "~" + "2051bd8e");
  });
  it("sends a non-ASCII place as its UTF-8 bytes", () => {
    assert.equal(defaultSeat({}, "pc", "/é"), "@pc/cwd:/\u00c3\u00a9");
  });
});

describe("dataDir and baseURL", () => {
  it("follows the daemon's order", () => {
    assert.equal(dataDir({ MAIRC_HOME: "/m", XDG_DATA_HOME: "/x" }, "linux", "/h"), "/m");
    assert.equal(dataDir({ XDG_DATA_HOME: "/x", HOME: "/h" }, "linux", "/h"), join("/x", "mairc"));
    assert.equal(dataDir({ HOME: "/h" }, "linux", "/h"), join("/h", ".local", "share", "mairc"));
    assert.equal(dataDir({}, "darwin", "/Users/a"), join("/Users/a", "Library", "Application Support", "mairc"));
    assert.equal(dataDir({ LOCALAPPDATA: "C:\\L" }, "win32", ""), join("C:\\L", "mairc"));
  });
  it("takes listen from config.json, then MAIRC_LISTEN, then the default", () => {
    const home = mkdtempSync(join(tmpdir(), "mairc-sdk-"));
    assert.equal(baseURL({}, home), "http://127.0.0.1:4747");
    assert.equal(baseURL({ MAIRC_LISTEN: "127.0.0.1:5000" }, home), "http://127.0.0.1:5000");
    writeFileSync(join(home, "config.json"), '{"listen":"127.0.0.1:6000"}');
    assert.equal(baseURL({ MAIRC_LISTEN: "127.0.0.1:5000" }, home), "http://127.0.0.1:6000");
  });
  it("takes hub over listen: a spoke reaches the hub over HTTPS", () => {
    const home = mkdtempSync(join(tmpdir(), "mairc-sdk-"));
    writeFileSync(join(home, "config.json"), '{"listen":"127.0.0.1:6000","hub":"https://hub.tail1.ts.net/"}');
    assert.equal(baseURL({ MAIRC_LISTEN: "127.0.0.1:5000" }, home), "https://hub.tail1.ts.net");
    writeFileSync(join(home, "config.json"), '{"listen":"127.0.0.1:6000","hub":""}');
    assert.equal(baseURL({}, home), "http://127.0.0.1:6000");
  });
});
